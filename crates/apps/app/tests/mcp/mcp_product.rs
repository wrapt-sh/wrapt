//! The `product` MCP toolset through the assembled app and the in-process `ToolInvoker`
//! (DT4b B5, plan D12, D15, ADR-0012): the registry, visibility by scope and toolset, each tool
//! against the golden fixture (the same answers as the service), no raw ids in outputs and the
//! `dc:` hints. Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_CLICKHOUSE_*` (the tests skip
//! without ClickHouse and fail under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

#[path = "../../../../modules/analytics/impl/tests/golden/fixture.rs"]
mod fixture;
use crate::support;

use std::sync::Arc;

use serde_json::{Value, json};
use support::{MAYA, TOM, TestApp, config, grant_platform_roles, load_fixture_people, session_cx};
use wrapt_analytics::AnalyticsDeps;
use wrapt_analytics_api::{
    AdHocQuery, CatalogService, CreateMetric, MetricQueryRequest, QueryService,
};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::id::GrantId;
use wrapt_core::principal::{
    AgentScope, DataClass, DataClassSet, Principal, PrincipalKind, Role, Scope, ScopeSet,
};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_mcp_api::{Access, ToolError, Toolset};
use wrapt_testkit::TestDb;

const TOOLS: [&str; 8] = [
    "product.account_usage",
    "product.describe",
    "product.funnel",
    "product.impact",
    "product.query",
    "product.query_metric",
    "product.retention",
    "product.user_activity",
];

const WRITE_TOOLS: [&str; 2] = ["product.create_annotation", "product.propose_event"];

struct World {
    t: TestApp,
    _env: fixture::Env,
}

async fn world(name: &str) -> Option<World> {
    let env = fixture::Env::new(name).await?;
    env.load(&fixture::build()).await;
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let clock = wrapt_testkit::manual_clock();
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let mut cfg = config(&test, &[]);
    cfg.http.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
    let app = Box::pin(build_with(
        cfg,
        ProcessRole::Server,
        Overrides {
            db: Some(support::app_pool(&test).await),
            clickhouse: Some(env.handle.clone()),
            clock: Some(dyn_clock),
            ..Overrides::default()
        },
    ))
    .await
    .unwrap();
    let t = TestApp { test, app, clock };
    load_fixture_people(&t).await;
    t.app
        .platform
        .graph
        .sync_registry(
            t.test.db(),
            &Ctx::system("mcp.product.tests", t.clock.clone()),
        )
        .await
        .unwrap();
    for (id, slug, namespace) in [
        (1_i16, "web", "toucan"),
        (2, "quince-app", "quince"),
        (3, "pinned", "pin"),
        (4, "funnels", "fun"),
        (5, "retention", "ret"),
    ] {
        sqlx::query(
            "INSERT INTO analytics.property
                 (id, slug, name, kind, namespace, timezone, version, created_at, updated_at, project_id)
             OVERRIDING SYSTEM VALUE
             VALUES ($1, $2, 'Fictional property', 'web', $3, 'UTC', 1,
                     '2026-07-01T00:00:00Z', '2026-07-01T00:00:00Z', '01930000-0000-7000-8000-00000000de01')",
        )
        .bind(id)
        .bind(slug)
        .bind(namespace)
        .execute(t.test.admin())
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO analytics.reconcile_state (id, last_success_started_at)
         VALUES (true, $1::text::timestamptz)",
    )
    .bind("2026-10-20T13:00:00Z")
    .execute(t.test.admin())
    .await
    .unwrap();
    Some(World { t, _env: env })
}

fn scopes(list: &[&str]) -> ScopeSet {
    list.iter().map(|s| s.parse::<Scope>().unwrap()).collect()
}

impl World {
    fn cx(&self, principal: Principal, actor: Actor) -> Ctx {
        let clock: Arc<dyn Clock> = self.t.clock.clone();
        Ctx::builder(actor, principal, clock).build().unwrap()
    }

    /// A PAT of Maya's with `list`.
    fn pat(&self, list: &[&str]) -> Ctx {
        let principal =
            Principal::new(MAYA, Role::Member, PrincipalKind::Pat).with_scopes(scopes(list));
        self.cx(principal, Actor::User { user_id: MAYA })
    }

    /// A PAT with `list` and the data classes `classes`.
    fn pat_with(&self, list: &[&str], classes: &[DataClass]) -> Ctx {
        let principal = Principal::new(MAYA, Role::Member, PrincipalKind::Pat)
            .with_scopes(scopes(list))
            .with_data_classes(DataClassSet::from_iter(classes.iter().copied()));
        self.cx(principal, Actor::User { user_id: MAYA })
    }

    fn agent(&self, toolsets: &[&str], list: &[&str]) -> Ctx {
        self.agent_with(toolsets, list, None)
    }

    /// An agent whose `product:write` policy is `mode`.
    fn writer(&self, mode: wrapt_core::agent::PolicyMode) -> Ctx {
        self.agent_with(
            &["product-write"],
            &["product:read", "product:write"],
            Some(mode),
        )
    }

    fn agent_with(
        &self,
        toolsets: &[&str],
        list: &[&str],
        mode: Option<wrapt_core::agent::PolicyMode>,
    ) -> Ctx {
        let info = AgentInfo {
            kind: AgentKind::Thread,
            reference: "TH-1".parse().unwrap(),
            grant_id: GrantId::new(),
            provider: "codex".to_owned(),
        };
        let scope = AgentScope::new(
            info.grant_id,
            info.reference.clone(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        )
        .with_toolsets(toolsets.iter().copied());
        let scope = match mode {
            Some(mode) => scope.with_policies(
                wrapt_core::agent::WritePolicies::new()
                    .with(wrapt_core::agent::PolicyKey::Any, mode),
            ),
            None => scope,
        };
        let principal = Principal::new(MAYA, Role::Member, PrincipalKind::Agent)
            .with_scopes(scopes(list))
            .with_agent(scope);
        self.cx(
            principal,
            Actor::Agent {
                user_id: MAYA,
                agent: info,
            },
        )
    }

    fn deps(&self) -> AnalyticsDeps {
        let p = &self.t.app.platform;
        AnalyticsDeps {
            db: p.db.clone(),
            settings: p.settings.clone(),
            clock: p.clock.clone(),
            graph: p.graph.clone(),
            events: p.events.clone(),
            identity: p.identity.clone(),
            clickhouse: p.clickhouse.clone(),
            archive: None,
            jobs: wrapt_jobs::LateJobs::new(),
        }
    }

    fn service(&self) -> wrapt_analytics::Service {
        wrapt_analytics::service(self.deps())
    }

    async fn create(&self, as_user: wrapt_core::id::UserId, spec: Value) -> String {
        let cx = session_cx(&self.t, as_user, Role::Member, 60);
        let cx = Ctx::builder(
            cx.actor().clone(),
            cx.principal()
                .clone()
                .with_data_classes(DataClassSet::from_iter([DataClass::Revenue])),
            self.t.clock.clone(),
        )
        .build()
        .unwrap();
        CatalogService::create(
            &self.service(),
            &cx,
            CreateMetric {
                spec: Some(serde_json::from_value(spec).unwrap()),
                yaml: None,
            },
        )
        .await
        .unwrap()
        .key
    }

    async fn call(&self, cx: &Ctx, tool: &str, args: Value) -> Result<Value, ToolError> {
        self.t
            .app
            .platform
            .tools
            .call(cx, &tool.replace('.', "_"), args)
            .await
            .map(|out| out.value)
    }

    async fn names(&self, cx: &Ctx) -> Vec<String> {
        let mut names: Vec<String> = self
            .t
            .app
            .platform
            .tools
            .tools(cx)
            .await
            .into_iter()
            .map(|i| i.name)
            .filter(|n| n.starts_with("product."))
            .collect();
        names.sort();
        names
    }
}

fn weekly(slug: &str) -> Value {
    json!({
        "slug": slug, "name": "Purchases per week", "source": "product", "namespace": "toucan",
        "type": "count", "event": "purchase", "grain": "week", "unit": "account",
    })
}

fn revenue_metric() -> Value {
    json!({
        "slug": "new_mrr", "name": "New MRR", "source": "revenue", "namespace": "toucan",
        "type": "sum", "unit": "account",
        "fact": {"view": "facts", "column": "mrr_delta_cents", "time": "event_ts",
                 "filters": [{"field": "kind", "op": "eq", "value": "new"}]},
    })
}

/// The ids no output may carry: `query_id` and `*_id` members, and any UUID value (a series
/// `id` such as `A` is a label, not an id).
fn assert_no_raw_ids(value: &Value, path: &str) {
    match value {
        Value::Object(map) => {
            for (key, inner) in map {
                assert!(
                    key != "query_id" && !key.ends_with("_id"),
                    "raw id member `{path}/{key}`"
                );
                assert_no_raw_ids(inner, &format!("{path}/{key}"));
            }
        }
        Value::String(text) => {
            assert!(
                text.parse::<uuid::Uuid>().is_err(),
                "uuid value at `{path}`"
            );
        }
        Value::Array(items) => {
            for (n, inner) in items.iter().enumerate() {
                assert_no_raw_ids(inner, &format!("{path}/{n}"));
            }
        }
        _ => {}
    }
}

/// The service's answer as JSON without the member the tools drop.
fn without_query_id(mut value: Value) -> Value {
    fn strip(value: &mut Value) {
        match value {
            Value::Object(map) => {
                map.remove("query_id");
                map.values_mut().for_each(strip);
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    strip(&mut value);
    value
}

#[tokio::test]
async fn the_registry_holds_eight_read_tools_and_two_write_tools_named_product_dot() {
    let Some(w) = world("mcp_product_registry").await else {
        return;
    };
    let cx = w.pat(&["product:read"]);
    assert_eq!(w.names(&cx).await, TOOLS);
    assert!(TOOLS.len() <= 8);
    let listed = w.t.app.platform.tools.tools(&cx).await;
    for info in listed.iter().filter(|i| i.name.starts_with("product.")) {
        assert_eq!(info.toolset, Toolset::Product, "{}", info.name);
        assert_eq!(info.access, Access::Read, "{}", info.name);
        assert_eq!(info.wire_name, info.name.replace('.', "_"));
    }
    // A token without the module scope does not see them.
    assert!(w.names(&w.pat(&["tasks:read"])).await.is_empty());

    // The write tools are their own toolset and need `product:write`.
    let cx = w.pat(&["product:read", "product:write"]);
    let mut all: Vec<&str> = TOOLS.iter().chain(WRITE_TOOLS.iter()).copied().collect();
    all.sort_unstable();
    assert_eq!(w.names(&cx).await, all);
    for info in
        w.t.app
            .platform
            .tools
            .tools(&cx)
            .await
            .into_iter()
            .filter(|i| WRITE_TOOLS.contains(&i.name.as_str()))
    {
        assert_eq!(info.toolset, Toolset::ProductWrite, "{}", info.name);
        assert_eq!(info.access, Access::Write, "{}", info.name);
    }
}

#[tokio::test]
async fn the_write_tools_need_the_scope_and_the_product_write_toolset_for_agents() {
    let Some(w) = world("mcp_product_write_visibility").await else {
        return;
    };
    let both = ["product:read", "product:write"];
    assert_eq!(
        w.names(&w.agent(&["product-write"], &both)).await,
        WRITE_TOOLS,
        "toolset product-write offers the two write tools"
    );
    assert!(
        w.names(&w.agent(&["product-write"], &["product:read"]))
            .await
            .is_empty(),
        "no product:write scope"
    );
    assert_eq!(
        w.names(&w.agent(&["product"], &both)).await,
        TOOLS,
        "the read toolset does not carry the write tools"
    );
}

#[tokio::test]
async fn an_agent_sees_the_tools_only_with_the_toolset_and_product_read() {
    let Some(w) = world("mcp_product_agent").await else {
        return;
    };
    assert_eq!(
        w.names(&w.agent(&["product"], &["product:read"])).await,
        TOOLS
    );
    assert!(
        w.names(&w.agent(&["product"], &["tasks:read"]))
            .await
            .is_empty(),
        "no product:read"
    );
    assert!(
        w.names(&w.agent(&["tasks"], &["product:read"]))
            .await
            .is_empty(),
        "no product toolset"
    );
    let hidden = w
        .call(
            &w.agent(&["product"], &["tasks:read"]),
            "product.describe",
            json!({"kind": "schema"}),
        )
        .await
        .unwrap_err();
    assert_eq!(hidden.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn describe_lists_events_metrics_one_metric_and_the_schema_by_name() {
    let Some(w) = world("mcp_product_describe").await else {
        return;
    };
    let key = w.create(TOM, weekly("purchases_weekly")).await;
    let cx = w.agent(&["product"], &["product:read"]);

    let events = w
        .call(
            &cx,
            "product.describe",
            json!({"kind": "events", "namespace": "toucan"}),
        )
        .await
        .unwrap();
    let names: Vec<&str> = events["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"purchase"), "{events}");

    let metrics = w
        .call(&cx, "product.describe", json!({"kind": "metrics"}))
        .await
        .unwrap();
    assert_eq!(metrics["items"][0]["key"], key);
    assert_eq!(metrics["items"][0]["name"], "Purchases per week");
    assert_eq!(metrics["items"][0]["owner"]["handle"], "@tom");
    assert_no_raw_ids(&metrics, "");

    let metric = w
        .call(
            &cx,
            "product.describe",
            json!({"kind": "metric", "key": key}),
        )
        .await
        .unwrap();
    assert_eq!(metric["key"], key);
    assert_eq!(metric["owner"]["name"], "Tom Becker");
    assert!(metric["sentence"].as_str().unwrap().contains("purchase"));
    assert!(metric["usages"].is_array());
    assert_no_raw_ids(&metric, "");

    let schema = w
        .call(&cx, "product.describe", json!({"kind": "schema"}))
        .await
        .unwrap();
    let fields: Vec<&str> = schema["dimensions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["name"].as_str().unwrap())
        .collect();
    assert!(fields.contains(&"country") && fields.contains(&"properties.*"));

    // A missing key is a not_found problem; a metric kind without a key is invalid.
    let missing = w
        .call(
            &cx,
            "product.describe",
            json!({"kind": "metric", "key": "MET-99"}),
        )
        .await
        .unwrap_err();
    assert_eq!(missing.code, ErrorCode::NotFound);
    let keyless = w
        .call(&cx, "product.describe", json!({"kind": "metric"}))
        .await
        .unwrap_err();
    assert_eq!(keyless.code, ErrorCode::ValidationFailed);
}

#[tokio::test]
async fn query_metric_and_the_ad_hoc_tools_answer_what_the_service_answers() {
    let Some(w) = world("mcp_product_queries").await else {
        return;
    };
    let key = w.create(TOM, weekly("purchases_weekly")).await;
    let cx = w.agent(&["product"], &["product:read"]);
    let svc = w.service();
    let range = json!({"from": "2026-08-03T00:00:00Z", "to": "2026-10-12T00:00:00Z"});

    // query_metric
    let request = json!({"range": range, "segments": ["country"]});
    let got = w
        .call(
            &cx,
            "product.query_metric",
            json!({"key": key, "range": range, "segments": ["country"]}),
        )
        .await
        .unwrap();
    let direct = QueryService::query_metric(
        &svc,
        &cx,
        &key,
        serde_json::from_value::<MetricQueryRequest>(request).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(
        got["series"],
        without_query_id(serde_json::to_value(&direct.series).unwrap())
    );
    assert_eq!(got["metric"]["key"], key);
    assert_eq!(got["metric"]["name"], "Purchases per week");
    assert_eq!(got["meta"]["version"], 1);
    assert_no_raw_ids(&got, "");

    // query: a trend and a breakdown
    let trend = json!({
        "kind": "trend", "namespace": "toucan", "grain": "week", "range": range,
        "series": [{"id": "A", "event": "purchase", "measure": {"type": "count"}}],
    });
    let got = w.call(&cx, "product.query", trend.clone()).await.unwrap();
    let direct = QueryService::query(
        &svc,
        &cx,
        serde_json::from_value::<AdHocQuery>(trend).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(
        got,
        without_query_id(serde_json::to_value(&direct).unwrap())
    );
    assert_eq!(got["kind"], "trend");
    assert_no_raw_ids(&got, "");

    let breakdown = json!({
        "kind": "breakdown", "namespace": "toucan", "fields": ["country"], "range": range,
        "measure": {"id": "A", "event": "purchase", "measure": {"type": "count"}},
    });
    let got = w
        .call(&cx, "product.query", breakdown.clone())
        .await
        .unwrap();
    let direct = QueryService::query(
        &svc,
        &cx,
        serde_json::from_value::<AdHocQuery>(breakdown).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(
        got,
        without_query_id(serde_json::to_value(&direct).unwrap())
    );
    assert_eq!(got["kind"], "breakdown");

    // The other kinds belong to other tools.
    let wrong = w
        .call(&cx, "product.query", json!({"kind": "funnel"}))
        .await
        .unwrap_err();
    assert_eq!(wrong.code, ErrorCode::ValidationFailed);

    // funnel
    let funnel = json!({
        "namespace": "fun", "window": "14d", "unit": "user", "order": "ordered", "range": range,
        "steps": [{"event": "signup"}, {"event": "purchase"}],
    });
    let got = w.call(&cx, "product.funnel", funnel.clone()).await.unwrap();
    let mut tagged = funnel.clone();
    tagged["kind"] = json!("funnel");
    let direct = QueryService::query(
        &svc,
        &cx,
        serde_json::from_value::<AdHocQuery>(tagged).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(
        got,
        without_query_id(serde_json::to_value(&direct).unwrap())
    );
    assert_eq!(got["kind"], "funnel");
    assert_no_raw_ids(&got, "");

    // retention
    let retention = json!({
        "namespace": "ret", "cohort": "account_created", "return": {"event": "login"},
        "period": "week", "periods": 3, "mode": "bounded", "unit": "user", "range": range,
    });
    let got = w
        .call(&cx, "product.retention", retention.clone())
        .await
        .unwrap();
    let mut tagged = retention.clone();
    tagged["kind"] = json!("retention");
    let direct = QueryService::query(
        &svc,
        &cx,
        serde_json::from_value::<AdHocQuery>(tagged).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(
        got,
        without_query_id(serde_json::to_value(&direct).unwrap())
    );
    assert_eq!(got["kind"], "retention");
}

#[tokio::test]
async fn dropoff_lists_follow_the_service_rule_for_account_and_person_units() {
    let Some(w) = world("mcp_product_dropoff").await else {
        return;
    };
    let range = json!({"from": "2026-08-03T00:00:00Z", "to": "2026-10-12T00:00:00Z"});
    let funnel = |unit: &str| {
        json!({
            "namespace": "fun", "window": "14d", "unit": unit, "order": "ordered",
            "range": range,
            "steps": [{"event": "signup"}, {"event": "purchase"}],
            "dropoff": {"step": 1, "limit": 5},
        })
    };
    // Without `dc:analytics.pii`: account ids come back.
    let cx = w.pat(&["product:read"]);
    let got = w
        .call(&cx, "product.funnel", funnel("account"))
        .await
        .unwrap();
    let list = &got["dropoff"];
    let total = list["total"].as_u64().unwrap();
    let units = list["units"].as_array().unwrap();
    assert!(total > 0, "{got}");
    assert_eq!(units.len() as u64, total.min(5), "{got}");
    assert!(
        units
            .iter()
            .all(|u| !u["unit"].as_str().unwrap().is_empty())
    );
    assert!(units.iter().all(|u| u.get("user_id").is_none()), "{got}");

    // Person units: the total and a note, no ids.
    let got = w.call(&cx, "product.funnel", funnel("user")).await.unwrap();
    let list = &got["dropoff"];
    assert!(list["total"].as_u64().unwrap() > 0, "{got}");
    assert!(list["units"].as_array().unwrap().is_empty(), "{got}");
    assert!(
        got["meta"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|n| n.as_str().unwrap().contains("analytics.pii")),
        "{got}"
    );
    assert!(!got.to_string().contains("user_id"), "{got}");

    // With the class the ids are there.
    let cx = w.pat_with(
        &["product:read", "dc:analytics.pii"],
        &[DataClass::AnalyticsPii],
    );
    let got = w.call(&cx, "product.funnel", funnel("user")).await.unwrap();
    assert!(
        !got["dropoff"]["units"].as_array().unwrap().is_empty(),
        "{got}"
    );
}

#[tokio::test]
async fn data_class_failures_answer_with_the_adr_0012_hint() {
    let Some(w) = world("mcp_product_hints").await else {
        return;
    };
    let mrr = w.create(TOM, revenue_metric()).await;
    let range = json!({"from": "2026-08-03T00:00:00Z", "to": "2026-10-12T00:00:00Z"});

    // A revenue metric without `dc:revenue`.
    let cx = w.pat(&["product:read", "revenue:read"]);
    let err = w
        .call(
            &cx,
            "product.query_metric",
            json!({"key": mrr, "range": range}),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden, "{err}");
    let hint = err.hint.clone().unwrap();
    assert!(hint.contains("dc:revenue"), "{hint}");
    // With the class the metric is found; Revenue is not wired in this app, so it is unavailable
    // rather than forbidden.
    let cx = w.pat_with(
        &["product:read", "revenue:read", "dc:revenue"],
        &[DataClass::Revenue],
    );
    let err = w
        .call(
            &cx,
            "product.query_metric",
            json!({"key": mrr, "range": range}),
        )
        .await
        .unwrap_err();
    assert_ne!(err.code, ErrorCode::Forbidden, "{err}");

    // Personal fields need `dc:analytics.pii`.
    let cx = w.pat(&["product:read"]);
    // A breakdown by a personal field is refused the same way.
    let err = w
        .call(
            &cx,
            "product.query",
            json!({
                "kind": "breakdown", "namespace": "toucan", "fields": ["person.email_domain"],
                "range": range,
                "measure": {"id": "A", "event": "purchase", "measure": {"type": "count"}},
            }),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden, "{err}");
    assert!(err.hint.unwrap().contains("dc:analytics.pii"));
}

async fn annotate(w: &World, cx: &Ctx, label: &str) -> Result<Value, ToolError> {
    w.call(
        cx,
        "product.create_annotation",
        json!({"kind": "flag", "label": label, "at": "2026-09-20T00:00:00Z", "namespace": "toucan",
               "ref": "T-1", "idempotency_key": uuid::Uuid::now_v7().to_string()}),
    )
    .await
}

#[tokio::test]
async fn create_annotation_is_direct_with_product_write_and_refused_without() {
    let Some(w) = world("mcp_product_annotation").await else {
        return;
    };
    // An agent with the scope annotates at once, in its owner's name.
    let cx = w.writer(wrapt_core::agent::PolicyMode::Direct);
    let made = annotate(&w, &cx, "Checkout rollout").await.unwrap();
    assert_eq!(made["label"], "Checkout rollout");
    assert_eq!(made["origin"], "manual");
    assert!(made.get("created_by").is_none() && made.get("source_entity_id").is_none());
    let id: uuid::Uuid = made["annotation_id"].as_str().unwrap().parse().unwrap();
    let stored =
        wrapt_analytics_api::AnnotationService::get(&w.service(), &w.pat(&["product:read"]), id)
            .await
            .unwrap();
    assert_eq!(stored.created_by, Some(MAYA.as_uuid()));

    // Without the scope the agent cannot reach the tool at all, and the service refuses it too.
    let read_only = w.agent(&["product-write"], &["product:read"]);
    let hidden = annotate(&w, &read_only, "No").await.unwrap_err();
    assert_eq!(hidden.code, ErrorCode::NotFound);
    let refused = wrapt_analytics_api::AnnotationService::create(
        &w.service(),
        &read_only,
        serde_json::from_value(
            json!({"kind": "flag", "label": "No", "at": "2026-09-20T00:00:00Z"}),
        )
        .unwrap(),
    )
    .await
    .unwrap_err();
    assert_eq!(
        refused,
        wrapt_analytics_api::AnalyticsError::AgentWriteUnavailable
    );

    // A bad argument names the problem.
    let bad = w
        .call(
            &cx,
            "product.create_annotation",
            json!({"kind": "flag", "label": "", "at": "2026-09-20T00:00:00Z", "idempotency_key": "k"}),
        )
        .await
        .unwrap_err();
    assert_eq!(bad.code, ErrorCode::ValidationFailed);
}

/// Finding 4: the tool's idempotency key replays the first annotation and refuses reuse.
#[tokio::test]
async fn create_annotation_replays_under_its_idempotency_key() {
    let Some(w) = world("mcp_product_annotation_key").await else {
        return;
    };
    let cx = w.writer(wrapt_core::agent::PolicyMode::Direct);
    let call = |label: &str, key: &str| {
        w.call(
            &cx,
            "product.create_annotation",
            json!({"kind": "flag", "label": label, "at": "2026-09-20T00:00:00Z",
                   "namespace": "toucan", "idempotency_key": key}),
        )
    };
    let first = call("Checkout rollout", "retry-1").await.unwrap();
    let again = call("Checkout rollout", "retry-1").await.unwrap();
    assert_eq!(first, again);
    let reused = call("Another change", "retry-1").await.unwrap_err();
    assert_eq!(reused.code, ErrorCode::Conflict, "{reused}");
    let listed = wrapt_analytics_api::AnnotationService::list(
        &w.service(),
        &w.pat(&["product:read"]),
        wrapt_analytics_api::ListAnnotations::default(),
    )
    .await
    .unwrap();
    assert_eq!(listed.items.len(), 1, "{listed:?}");
}

/// Finding 2: the grant's write policy decides, through the tool and through the service.
#[tokio::test]
async fn create_annotation_follows_the_agents_write_policy() {
    use wrapt_core::agent::{Confidence, PolicyMode};
    let Some(w) = world("mcp_product_annotation_policy").await else {
        return;
    };
    let above = PolicyMode::DirectAbove {
        min_confidence: Confidence::from_thousandths(800).unwrap(),
    };
    for mode in [PolicyMode::Review, above, PolicyMode::Deny] {
        let cx = w.writer(mode);
        let err = annotate(&w, &cx, "Held").await.unwrap_err();
        assert_eq!(err.code, ErrorCode::Forbidden, "{mode:?}: {err}");
        let direct = wrapt_analytics_api::AnnotationService::create(
            &w.service(),
            &cx,
            serde_json::from_value(
                json!({"kind": "flag", "label": "Held", "at": "2026-09-20T00:00:00Z"}),
            )
            .unwrap(),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                direct,
                wrapt_analytics_api::AnalyticsError::ReviewRequired
                    | wrapt_analytics_api::AnalyticsError::Forbidden
            ),
            "{mode:?}: {direct:?}"
        );
    }
    // `record_only` answers recorded and writes nothing.
    let recorder = w.writer(PolicyMode::RecordOnly);
    let out = annotate(&w, &recorder, "Not kept").await.unwrap();
    assert_eq!(out, json!({"status": "recorded"}));
    let listed = wrapt_analytics_api::AnnotationService::list(
        &w.service(),
        &w.pat(&["product:read"]),
        wrapt_analytics_api::ListAnnotations::default(),
    )
    .await
    .unwrap();
    assert!(listed.items.is_empty(), "{listed:?}");
}

#[tokio::test]
async fn impact_answers_one_annotation_a_range_and_what_moved() {
    let Some(w) = world("mcp_product_impact").await else {
        return;
    };
    let writer = w.writer(wrapt_core::agent::PolicyMode::Direct);
    let made = annotate(&w, &writer, "Checkout rollout").await.unwrap();
    let id = made["annotation_id"].as_str().unwrap().to_owned();
    let cx = w.agent(&["product"], &["product:read"]);

    // One annotation: the annotation and its (here: no default metric) readouts.
    let got = w
        .call(&cx, "product.impact", json!({"annotation_id": id}))
        .await
        .unwrap();
    assert_eq!(got["annotations"][0]["label"], "Checkout rollout");
    assert_eq!(got["annotations"][0]["annotation_id"], id.as_str());
    assert!(
        got["items"].is_array() && got["restricted"].is_array(),
        "{got}"
    );
    assert!(!got.to_string().contains("created_by"), "{got}");
    let direct = wrapt_analytics_api::ImpactService::query(
        &w.service(),
        &cx,
        wrapt_analytics_api::ImpactQuery::ByAnnotation {
            annotation_id: id.parse().unwrap(),
            metric_keys: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        got["items"],
        without_query_id(serde_json::to_value(&direct.items).unwrap())
    );

    // A range without a metric lists the annotations of the range with their readouts.
    let range = json!({"from": "2026-09-01T00:00:00Z", "to": "2026-10-01T00:00:00Z"});
    let got = w
        .call(
            &cx,
            "product.impact",
            json!({"from": range["from"], "to": range["to"]}),
        )
        .await
        .unwrap();
    assert_eq!(got["annotations"].as_array().unwrap().len(), 1, "{got}");
    // Outside the range there is nothing.
    let got = w
        .call(
            &cx,
            "product.impact",
            json!({"from": "2026-01-01T00:00:00Z", "to": "2026-02-01T00:00:00Z"}),
        )
        .await
        .unwrap();
    assert!(got["annotations"].as_array().unwrap().is_empty(), "{got}");

    // What moved needs a certified metric: a draft one is a conflict, an unknown one not found.
    let key = w.create(TOM, weekly("purchases_weekly")).await;
    let err = w
        .call(
            &cx,
            "product.impact",
            json!({"metric_key": key, "from": range["from"], "to": range["to"]}),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict, "{err}");

    // Arguments that do not fit together or are missing are validation problems.
    for args in [
        json!({}),
        json!({"annotation_id": id, "from": range["from"]}),
        json!({"from": range["from"], "to": range["to"], "limit": 0}),
        json!({"annotation_id": "not-a-uuid"}),
    ] {
        let err = w
            .call(&cx, "product.impact", args.clone())
            .await
            .unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationFailed, "{args}: {err}");
    }
    // Without the read scope the tool is hidden.
    let hidden = w
        .call(
            &w.agent(&["product"], &["tasks:read"]),
            "product.impact",
            json!({"annotation_id": id}),
        )
        .await
        .unwrap_err();
    assert_eq!(hidden.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn account_usage_counts_events_and_users_per_account_and_gates_the_users() {
    let Some(w) = world("mcp_product_account_usage").await else {
        return;
    };
    let cx = w.agent(&["product"], &["product:read"]);
    let range = json!({"from": "2026-08-03T00:00:00Z", "to": "2026-10-12T00:00:00Z"});
    let got = w
        .call(
            &cx,
            "product.account_usage",
            json!({"namespace": "toucan", "range": range, "event": "purchase"}),
        )
        .await
        .unwrap();
    let accounts = got["accounts"].as_array().unwrap();
    assert!(!accounts.is_empty(), "{got}");
    let names: Vec<&str> = accounts
        .iter()
        .map(|a| a["account"].as_str().unwrap())
        .collect();
    assert!(names.contains(&"Acme One"), "{got}");
    for row in accounts {
        assert!(row["events"].as_u64().unwrap() > 0, "{row}");
        assert!(row["active_users"].as_u64().unwrap() > 0, "{row}");
        assert!(
            row.get("email_domain").is_none(),
            "no people without the class: {row}"
        );
    }
    assert_no_raw_ids(&got, "");

    // One account by name.
    let one = w
        .call(
            &cx,
            "product.account_usage",
            json!({"namespace": "toucan", "range": range, "account": "Acme One", "event": "purchase"}),
        )
        .await
        .unwrap();
    assert_eq!(one["accounts"].as_array().unwrap().len(), 1, "{one}");

    // Users per account are people: refused without the class, with the hint; allowed with it.
    let with_users =
        json!({"namespace": "toucan", "range": range, "event": "purchase", "include_users": true});
    let err = w
        .call(&cx, "product.account_usage", with_users.clone())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden, "{err}");
    assert!(err.hint.unwrap().contains("dc:analytics.pii"));
    let pii = w.pat_with(
        &["product:read", "dc:analytics.pii"],
        &[DataClass::AnalyticsPii],
    );
    let got = w
        .call(&pii, "product.account_usage", with_users)
        .await
        .unwrap();
    assert!(
        got["accounts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a.get("email_domain").is_some()),
        "{got}"
    );
}

#[tokio::test]
async fn user_activity_needs_the_pii_class_and_lists_one_users_events() {
    let Some(w) = world("mcp_product_user_activity").await else {
        return;
    };
    // The feed covers the last 24 hours: move the clock to just after the user's last event.
    let last = fixture::build()
        .events
        .iter()
        .filter(|e| e.namespace == "toucan" && e.user_id == "user-1" && !e.is_bot && !e.is_internal)
        .map(|e| e.ts)
        .max()
        .unwrap();
    w.t.clock.set(wrapt_core::Timestamp::from_jiff(
        jiff::Timestamp::from_millisecond(last).unwrap() + jiff::SignedDuration::from_secs(3600),
    ));
    let args = json!({"user_id": "user-1", "namespace": "toucan"});

    // The registry's `dc:` scope answers with the ADR-0012 hint; the tool is not hidden.
    let plain = w.pat(&["product:read"]);
    let err = w
        .call(&plain, "product.user_activity", args.clone())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden, "{err}");
    assert!(err.hint.unwrap().contains("dc:analytics.pii"));
    // The same personal id as a filter of another tool is refused too.
    let filtered = json!({
        "kind": "breakdown", "namespace": "toucan", "fields": ["country"],
        "range": {"from": "2026-08-03T00:00:00Z", "to": "2026-10-12T00:00:00Z"},
        "measure": {"id": "A", "event": "purchase", "measure": {"type": "count"},
                    "filters": [{"field": "user_id", "op": "eq", "value": "user-1"}]},
    });
    let err = w
        .call(&plain, "product.query", filtered.clone())
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden, "{err}");
    let mut top = filtered;
    top["filters"] = json!([{"field": "user_id", "op": "eq", "value": "user-1"}]);
    top["measure"]["filters"] = json!([]);
    let err = w.call(&plain, "product.query", top).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::Forbidden, "{err}");

    let pii = w.pat_with(
        &["product:read", "dc:analytics.pii"],
        &[DataClass::AnalyticsPii],
    );
    let got = w.call(&pii, "product.user_activity", args).await.unwrap();
    let events = got["events"].as_array().unwrap();
    assert!(!events.is_empty(), "{got}");
    assert!(events.iter().all(|e| e["user_id"] == "user-1"), "{got}");
    assert_eq!(got["window"], "the last 24 hours");

    // Arguments are checked.
    let err = w
        .call(&pii, "product.user_activity", json!({"user_id": ""}))
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ValidationFailed);
}
